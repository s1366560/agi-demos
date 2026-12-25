import { usePackageBindings } from '@/plugins/packages/composition';
import { WorkspacePanel } from '@/plugins/packages/WorkspaceProvider';
import { PluginSurface } from './PluginSurface';
import { lookupMessage } from '@/plugins/packages/translations';
import { Fragment, useId, useMemo, type ComponentType, type ReactNode } from 'react';
import { PluginSdkProvider, usePluginSdk, type PluginSlotProps, type ClientUiContributions } from '@agistack/plugin-ui-sdk';
import type { RightbarLayoutProps } from '@agistack/plugin-ui-sdk';
import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import type { UiSlotContributionDto } from '@/generated/UiSlotContributionDto';
import { clientPluginRegistry, type PluginUiSdk } from './PluginUiSdk';
import { defaultSlotRegistry, SlotHost, SlotSessionProvider, type SlotRegistry, type SlotContext } from '@/slots/SlotRegistry';
import { isAllowedPluginAssetUrl } from '@/services/httpBase';
import { IncompatibleUi, isAllowedPluginModuleUrl, type ModuleLoader } from './clientBootGraph';
import { useSessionPackage } from './SessionPackage';
import { boundSlot, isPanelLayout, leasedPanel, usePanelLease, type SdkFactory } from './rightbar/panelLeases';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { useClientModule } from './useClientModule';
import { SandboxIframeHost } from './SandboxIframeHost';
import { usePageIndicator } from './frame/hostPage';
import { LayoutFrame, BottomFrame } from './rightbar/LayoutFrame';
import { selectedLayout } from './rightbar/layoutBinding';

type Legacy = UiSlotContributionDto & { plugin_id?: string };
type Slot = UiAssemblySlotDto | Legacy;
type Dispose = () => void;
const registries = new WeakMap<SlotRegistry, Map<string, Dispose>>();

function SlotModule({ item, context, props, next, children, load, lease, shared }: {
  shared?: boolean;
  lease?: UiLeaseDto;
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
  const header = item.slot === 'header.actions' && !!item.action_view;
  const skills = item.slot === 'workspace.resources' && item.plugin_id === 'agistack.skills-rules' && item.id === 'skills';
  const page = shared && header ? lease : undefined;
  const indicator = usePageIndicator(sdk,!!page && header && page.assembly.views.some(v=>
    v.full_view_id === item.action_view && v.view.nav_group === 'standalone'));
  const state = useClientModule(item.plugin_id, item.module_url ?? undefined, item.export_name ?? 'default',
    load, undefined, lease?.generation, lease, item.slot,
    skills ? 'SkillsProvider' :
    item.slot === 'rightbar.tab.body' && item.plugin_id === 'agistack.deliverables' ? 'DeliverablesProvider' : undefined);
  const ui = (state?.exports as { agistackUi?: ClientUiContributions } | undefined)?.agistackUi;
  const messages = state?.messages;
  const scoped = useMemo<PluginUiSdk>(() => {
    if (!messages) return sdk;
    const translate: PluginUiSdk['ui']['translate'] = (key, params) =>
      lookupMessage(messages, sdk.scope.getSnapshot().locale, key, params) ?? sdk.ui.translate(key, params);
    return { ...sdk, ui: { ...sdk.ui, translate } };
  }, [sdk, messages]);
  if (state?.error instanceof IncompatibleUi) return children ?? next?.() ?? null;
  if (state?.error) return <>
    {children ?? next?.()}
    <button style={{pointerEvents:'auto'}} className="btn ghost sm" type="button" onClick={state.retry} title={item.title}>
      {sdk.ui.translate('auth.retry')}
    </button>
  </>;
  if (!state?.component) return children ?? next?.() ?? null;
  const Component = state.component as ComponentType<PluginSlotProps<unknown>>;
  if (!load && item.slot==='workspace.rightbar')
    return <LayoutFrame Frame={Component} sdk={scoped} props={props as RightbarLayoutProps}/>;
  if (!load && item.slot==='workspace.bottom')
    return <BottomFrame Frame={Component} sdk={scoped} props={props as {mount:(node:HTMLDivElement|null)=>void}}/>;
  const target = item.action_view;
  const open = target?.startsWith(sdk.pluginId + ':') ? () => sdk.ui.navigate(target) : undefined;
  const extraProps =
    props && typeof props === 'object' && !Array.isArray(props)
      ? (props as Record<string, unknown>)
      : undefined;
  if (!load && item.plugin_id === 'agistack.dev-workspace' && item.slot === 'rightbar.tab.body' &&
      ((item.id === 'terminal' && item.export_name === 'TerminalTabSlot') ||
        (item.id === 'files' && item.export_name === 'FilesTabSlot'))) {
    return <WorkspacePanel {...extraProps} Frame={Component} sdk={scoped} name={item.id} props={props}/>;
  }
  const render = () => <PluginSurface messages={messages}><Component {...extraProps} {...context} {...local} sdk={scoped} props={props}
    open={open} {...{indicator}} config={state.config} next={next}>{children}</Component></PluginSurface>;
  if (!lease || shared) return render();
  const Provider = ui?.provider ?? Fragment;
  if (load && isPanelLayout(item.slot)) return render();
  return <PluginSdkProvider sdk={scoped}>
    <Provider>{render()}</Provider>
  </PluginSdkProvider>;
}

type SlotSdkFactory = (id: string, target?: UiLeaseDto | string | null) => PluginUiSdk;

function PageSlot({ item, makeSdk, ...rest }: Omit<Parameters<typeof SlotModule>[0], 'lease' | 'shared'> & {
  makeSdk: SlotSdkFactory;
}) {
  const { pages, viewPages, pageOwners } = usePackageBindings();
  const targetLease = item.action_view ? viewPages?.get(item.action_view) : undefined;
  const owned = !!pageOwners?.has(item.plugin_id);
  const lease = targetLease ?? (owned ? pages?.get(item.plugin_id) : undefined);
  // A root launcher can open the page before its lease arrives. Once leased,
  // the launcher and page must share the same authorized module and context.
  const launcher = item.scope === 'root' && item.slot === 'header.actions' && !!item.action_view;
  const pending = !launcher && owned;
  const candidate = lease ? boundSlot(lease, item) : undefined;
  // When a non-provider view lease uses a separate entry file from a root
  // launcher, do not hide the launcher behind the view's lease.
  const bound = candidate ?? (lease && !owned && launcher ? item : pending || lease ? undefined : item);
  if (!bound) return rest.children ?? rest.next?.() ?? null;
  const activeLease = candidate ? lease : undefined;
  const sdkTarget = activeLease
    ? (targetLease === activeLease && item.action_view ? item.action_view : undefined)
    : (owned ? undefined : null);
  const sdk = makeSdk(item.plugin_id, sdkTarget);
  if (sdk.pluginId !== item.plugin_id) throw Error('Slot owner mismatch');
  return <PluginSdkProvider sdk={sdk} sessionId={rest.context.sessionId}>
    <SlotModule key={activeLease?.lease_id} item={bound} {...rest} lease={activeLease} shared />
  </PluginSdkProvider>;
}

function SessionSlot({item,props,context,load}: {
  item:UiAssemblySlotDto; props:unknown; context:SlotContext; load?:ModuleLoader;
}) {
  const version = useSessionPackage(item.plugin_id);
  const {plan} = usePackageBindings();
  if (!version || version.session !== context.sessionId) return null;
  const bound = version.lease ? boundSlot(version.lease,item) : !context.sessionId && item;
  if (!bound) return null;
  if (bound.plugin_id === 'agistack.plan-todo' && bound.slot === 'rightbar.tab.body' && bound.id === 'plan' &&
      bound.export_name === 'PlanTabSlot' && plan && 'Tab' in plan) {
    const tab=props as {visible?:boolean;shortcut?:(event:unknown)=>void} | undefined;
    return <plan.Tab visible={tab?.visible} shortcut={tab?.shortcut}/>;
  }
  return <PluginSdkProvider sdk={version.sdk} sessionId={context.sessionId}>
    <SlotModule key={version.lease?.lease_id} item={bound} props={props} context={context}
      load={load} lease={version.lease} shared />
  </PluginSdkProvider>;
}

function BoundTab({ item, context, props, makeSdk, load }: {
  item: UiAssemblySlotDto; context: SlotContext; props: unknown; makeSdk: SdkFactory; load?: ModuleLoader;
}) {
  const layout = isPanelLayout(item.slot);
  const tab = layout ? 'layout' : (props as {id?: unknown} | undefined)?.id;
  const { current, retry } = usePanelLease(item, layout ? null : context.sessionId, typeof tab === 'string' ? tab : '', makeSdk);
  if (!current) return null;
  if (typeof current === 'string') {
    if (item.slot === 'workspace.bottom') return null;
    const { translate } = makeSdk(item.plugin_id).ui;
    const replace = current === 'layout-missing' && item.slot === 'workspace.rightbar'
      ? (props as RightbarLayoutProps).usePublishedLayout : undefined;
    const buttons = <>
      <button className="btn ghost sm" type="button" onClick={retry}>{translate('auth.retry')}</button>
      {replace && <button className="btn sm" type="button" data-testid="recover-panel-layout"
        onClick={() => void replace().catch(retry)}>{translate('rightbar.usePublished')}</button>}
    </>;
    return !layout ? buttons : <div role="status" style={{
      position:'fixed', right:16, bottom:16, zIndex:44, display:'flex', alignItems:'center', gap:8,
      padding:8, background:'var(--bg-surface)', border:'1px solid var(--border-hairline)', borderRadius:8,
    }}>{buttons}</div>;
  }
  const { lease, sdk } = current;
  const bound = boundSlot(lease, item);
  if (!bound) return null;
  return <PluginSdkProvider sdk={sdk} sessionId={context.sessionId}>
    <SlotModule key={lease.lease_id} item={bound} props={props} context={context} load={load} lease={lease} />
  </PluginSdkProvider>;
}

/** Keep assembly fields intact. Legacy overview items can only contribute buttons and cards. */
export function syncPluginUiSlots(
  registry: SlotRegistry,
  slots: readonly Slot[],
  onOpenPlugins?: (targetView?: string) => void,
  makeSdk?: SlotSdkFactory,
  load?: ModuleLoader,
  generations?: Record<string, string>,
  parallel?: readonly string[],
  sessions?: readonly string[],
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
    const leased = full && leasedPanel(full, parallel);
    nextKeys.add(key);
    const previous = active.get(key);
    active.set(key, registry.register<unknown>(item.slot, {
      id: 'plugin-slot:' + scopedId,
      pluginId: owner,
      order: item.order,
      rev: leased ? 'leased' : (owner && generations?.[owner]) || (full?.module_url ?? full?.asset_url)?.split('?rev=')[1],
      matchKey: full?.match_key ?? undefined,
      scope: full?.scope,
      render: (props, next, children, context) => {
        if (full?.entry && owner && makeSdk && context) {
          if (isPanelLayout(full.slot) && !selectedLayout(full,props)) return null;
          if (sessions?.includes(owner)) return <SessionSlot item={full} context={context} props={props} load={load} />;
          if (leased) return <BoundTab item={full} context={context} props={props} makeSdk={makeSdk} load={load} />;
          if (full.renderer === 'sandbox_iframe') {
            const sdk = makeSdk(owner);
            if (sdk.pluginId !== owner) throw Error('Slot owner mismatch');
            return <SandboxIframeHost pluginId={owner} title={full.title} assetUrl={full.asset_url!} sdk={sdk} />;
          }
          return <PageSlot item={full} makeSdk={makeSdk} props={props} context={context} next={next} load={load}>{children}</PageSlot>;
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
