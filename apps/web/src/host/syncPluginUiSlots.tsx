import { useId, useMemo, type ComponentType, type ReactNode } from 'react';
import { PluginSdkProvider, usePluginSdk, type PluginSlotProps } from '@agistack/plugin-ui-sdk';
import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import type { UiSlotContributionDto } from '@/generated/UiSlotContributionDto';
import { clientPluginRegistry, type PluginUiSdk } from './PluginUiSdk';
import { defaultSlotRegistry, SlotHost, SlotSessionProvider, type SlotRegistry, type SlotContext } from '@/slots/SlotRegistry';
import { isAllowedPluginAssetUrl } from '@/services/httpBase';
import { isAllowedPluginModuleUrl, type ModuleLoader } from './clientBootGraph';
import { useClientModule } from './useClientModule';
import { SandboxIframeHost } from './SandboxIframeHost';

type Legacy = UiSlotContributionDto & { plugin_id?: string };
type Slot = UiAssemblySlotDto | Legacy;
type Dispose = () => void;
const registries = new WeakMap<SlotRegistry, Map<string, Dispose>>();

function SlotModule({ item, context, props, next, children, load }: {
  item: UiAssemblySlotDto;
  context: SlotContext;
  props: unknown;
  next?: (override?: unknown) => ReactNode;
  children?: ReactNode;
  load?: ModuleLoader;
}) {
  const sdk = usePluginSdk();
  const mount = useId();
  const local = useMemo<Pick<PluginSlotProps, 'inject' | 'outlet'>>(() => {
    const key = (name: string) => sdk.pluginId + ':' + mount + ':' + name;
    return {
      inject: setup => context.inject(children => setup({
        defineSlot: (name, mode) => children.defineSlot(key(name), mode),
        register: (name, contribution) => children.register(key(name), {
          ...contribution, pluginId: sdk.pluginId, scope: context.scope,
        }),
      })),
      outlet: (name, props, matchKey) => (
        <SlotSessionProvider value={context.sessionId}>
          <SlotHost name={key(name)} props={props} matchKey={matchKey} />
        </SlotSessionProvider>
      ),
    };
  }, [context, sdk.pluginId, mount]);
  const state = useClientModule(item.plugin_id, item.module_url!, item.export_name ?? 'default', load);
  if (state?.error) return <>
    {children ?? next?.()}
    <button className="btn ghost sm" type="button" onClick={state.retry} title={item.title}>
      {sdk.ui.translate('auth.retry')}
    </button>
  </>;
  if (!state?.component) return children ?? next?.() ?? null;
  const Component = state.component as ComponentType<PluginSlotProps<unknown>>;
  const target = item.action_view;
  const open = target?.startsWith(sdk.pluginId + ':') ? () => sdk.ui.navigate(target) : undefined;
  return <Component {...context} {...local} sdk={sdk} props={props} open={open}
    config={state.config} next={next}>{children}</Component>;
}

/** Keep assembly fields intact. Legacy overview items can only contribute buttons and cards. */
export function syncPluginUiSlots(
  registry: SlotRegistry,
  slots: readonly Slot[],
  onOpenPlugins?: (targetView?: string) => void,
  makeSdk?: (pluginId: string) => PluginUiSdk,
  load?: ModuleLoader,
  generations?: Record<string, string>,
): void {
  const active = registries.get(registry) ?? new Map<string, Dispose>();
  registries.set(registry, active);
  const nextKeys = new Set<string>();
  for (const item of slots) {
    const full = 'renderer' in item ? item : undefined;
    const target = 'action_view' in item ? item.action_view : item.action_tab;
    const owner = item.plugin_id;
    if (owner && target && !target.startsWith(owner + ':')) continue;
    const scopedId = owner ? owner + ':' + item.id : item.id;
    const key = item.slot + '::' + scopedId;
    if (full?.entry) {
      if (!makeSdk || !owner) continue;
      if (full.renderer === 'client_module') {
        if (!full.module_url || !isAllowedPluginModuleUrl(full.module_url, owner) ||
            full.module_url.split('?')[0] !== `/api/v1/plugins/${owner}/assets/${full.entry}`) continue;
      } else if (full.renderer === 'sandbox_iframe') {
        if (!full.asset_url || !isAllowedPluginAssetUrl(full.asset_url, owner) ||
            full.asset_url.split('?')[0] !== `/api/v1/plugins/${owner}/assets/${full.entry}`) continue;
      } else continue;
    } else if (owner && item.slot === 'header.actions' && !target) continue;
    nextKeys.add(key);
    const previous = active.get(key);
    active.set(key, registry.register<unknown>(item.slot, {
      id: 'plugin-slot:' + scopedId,
      pluginId: owner,
      order: item.order,
      rev: (owner && generations?.[owner]) || (full?.module_url ?? full?.asset_url)?.split('?rev=')[1],
      matchKey: full?.match_key ?? undefined,
      scope: full?.scope,
      render: (props, next, children, context) => {
        if (full?.entry && owner && makeSdk && context) {
          const sdk = makeSdk(owner);
          if (sdk.pluginId !== owner) throw Error('Slot owner mismatch');
          if (full.renderer === 'sandbox_iframe') {
            return <SandboxIframeHost pluginId={owner} title={full.title} assetUrl={full.asset_url!} sdk={sdk} />;
          }
          return <PluginSdkProvider sdk={sdk} sessionId={context.sessionId}>
            <SlotModule item={full} props={props} context={context} next={next} load={load}>{children}</SlotModule>
          </PluginSdkProvider>;
        }
        if (item.slot === 'header.actions' && target && owner && makeSdk) {
          const Action = clientPluginRegistry.getHeaderAction(target);
          if (Action) {
            const sdk = makeSdk(owner);
            return <PluginSdkProvider sdk={sdk} sessionId={context?.sessionId}>
              <Action sdk={sdk} open={() => onOpenPlugins?.(target)} />
            </PluginSdkProvider>;
          }
        }
        if (item.slot === 'settings.section') {
          return (
            <div className="card" data-testid={`plugin-slot-${item.id}`}>
              <div className="card-title">
                <span>{item.title}</span>
                {item.badge && <span className="pill ok">{item.badge}</span>}
              </div>
              {item.description && <div style={{fontSize:12,color:'var(--text-muted)'}}>{item.description}</div>}
            </div>
          );
        }
        return <button type="button" className="btn ghost sm" data-testid={`plugin-slot-${item.id}`}
          title={item.description || item.title}
          onClick={() => {
            if (full?.action_event && owner && makeSdk && !target) {
              const sdk = makeSdk(owner);
              void sdk.events.publish(full.action_event, {}).catch(() => sdk.ui.notify('Plugin action failed'));
            } else onOpenPlugins?.(target ?? undefined);
          }}>
          <span>{item.title}</span>
          {item.badge && <span className="pill" style={{fontSize:10}}>{item.badge}</span>}
        </button>;
      },
    }));
    previous?.();
  }
  for (const [key, dispose] of active) {
    if (!nextKeys.has(key)) {
      dispose();
      active.delete(key);
    }
  }
}

export function clearPluginUiSlots(registry: SlotRegistry = defaultSlotRegistry): void {
  const active = registries.get(registry);
  if (!active) return;
  for (const dispose of active.values()) dispose();
  registries.delete(registry);
}
