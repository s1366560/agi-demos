// This entry runs exclusively in the opaque document. Only structured data
// and the single transferred port cross the document boundary.
import type { GuestEnvironment, GuestExtension } from './channel';
import { layoutGuest } from './layoutGuest';
import { workspaceGuest } from './workspaceGuest';
import { agentGuest } from './agentGuest';
import { guestAgentTransport } from './agentTransportGuest';
import { guestPlan } from './guestPlan';
import { connectGuest } from './guestBoot';
import { createRoot } from 'react-dom/client';
import type { ComponentType } from 'react';
import { PluginSdkProvider, UiSurfaceProvider, type PluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { MarkdownBody } from '@agistack/ui-primitives';
import '../sharedRuntime';
import { formatDuration,formatRelativeTime } from '@/i18n/timeFormat';
import { EN_DICTIONARY } from '@/i18n/dictionaries/en';
import { ZH_CN_DICTIONARY } from '@/i18n/dictionaries/zh-CN';
import { lookupMessage, packageTranslations } from '@/plugins/packages/translations';
import '@/styles/index.css';
import type { FrameBoot } from './types';
import { guestEditor } from './editorChannel';
import { composerSlot } from './composerPopup';
import { selectorPorts, selectorSurface } from './guestSelector';
import { guestHydration } from './guestHydration';
import { guestPage, pageFocus } from './guestPage';
import { guestRoutes } from './guestRoutes';
import { guestProvider } from './guestProvider';

function blob(code: string) {
  return URL.createObjectURL(new Blob([code], {type:'text/javascript'}));
}

function mapImports(boot: FrameBoot) {
  const imports: Record<string,string> = Object.create(null);
  for (const [url, source] of Object.entries(boot.resources.modules)) imports[url] = blob(source);
  const script = document.createElement('script');
  script.type = 'importmap';
  script.nonce = document.querySelector<HTMLMetaElement>('meta[property="csp-nonce"]')?.nonce ?? '';
  script.textContent = JSON.stringify({imports});
  document.head.append(script);
  for (const css of boot.resources.styles) {
    const style = document.createElement('style');
    style.dataset.plugin = boot.plugin;
    style.textContent = css;
    document.head.append(style);
  }
}

const SCROLLABLE_FLOW_VIEWS = new Set([
  'agistack.mcp:mcp',
  'agistack.memory-graph:memory',
  'agistack.orchestration:schedules',
  'agistack.subagent-team:team',
  'agistack.cloud-edge:cloud-edge-devices',
]);

export function configureSettingsSurface(
  root: HTMLElement,
  boot: Pick<FrameBoot, 'surface' | 'inline' | 'channel' | 'slot'> & Partial<Pick<FrameBoot, 'plugin' | 'name'>>,
) {
  if (boot.inline) {
    root.classList.add('inline');
    return;
  }
  const viewKey = boot.plugin && boot.name ? `${boot.plugin}:${boot.name}` : '';
  const scrollableFrame =
    boot.surface === 'settings' ||
    boot.slot === 'workspace.resources' ||
    boot.slot === 'orchestration.workflows' ||
    (boot.surface === 'views' && SCROLLABLE_FLOW_VIEWS.has(viewKey));
  if (scrollableFrame) root.classList.add('settings-surface');
}

export function observePreferencesHeight(root: HTMLElement, send: (method: string, ...args: unknown[]) => void) {
  root.ownerDocument.body.style.overflowY = 'auto';
  root.style.height = 'max-content';
  const report = () => {
    const measured = Math.ceil(Math.max(root.offsetHeight, root.scrollHeight, root.getBoundingClientRect().height));
    if (measured > 0) send('height', measured);
  };
  const observer = new ResizeObserver(report);
  observer.observe(root);
  return observer;
}

async function mount(boot: FrameBoot, port: MessagePort) {
  const root = document.getElementById('root')!;
  root.dataset.plugin = boot.plugin;
  configureSettingsSurface(root, boot);
  if (boot.inline || boot.channel === 'agent-sidebar') {
    for (const node of [document.documentElement, document.body, root]) node.style.background = 'transparent';
  }
  document.documentElement.dataset.theme = boot.theme;
  mapImports(boot);
  const module = await import(/* @vite-ignore */ boot.entry);
  const ui = module.agistackUi;
  if (ui && ui.sdkVersion !== 1) throw Error('Unsupported SDK');
  const isSelector = boot.slot === composerSlot && boot.providerPort === 'LlmProvider' && boot.surface === 'slot' && boot.name === 'ActiveModelSelector';
  const bindings = isSelector ? selectorPorts(ui,module,boot.version) : undefined;
  if (isSelector && !bindings) return port.postMessage({method:'incompatible',args:[]});
  const messages = await packageTranslations(boot.plugin,boot.version,module);
  const plan = boot.plugin === 'agistack.plan-todo' && boot.providerPort === 'PlanSurface';
  if (plan && (!module.PlanSurface || !module[boot.name])) return port.postMessage({method:'incompatible',args:[]});
  const Component: ComponentType<Record<string,unknown>> = plan ? module.PlanSurface : bindings ? bindings.ActiveModelSelector as ComponentType<Record<string,unknown>>
    : boot.surface === 'slot' ? module[boot.name]
    : ui ? ui[boot.surface]?.[boot.name]
      : boot.surface === 'settings' ? module.Settings ?? module.default ?? module.View : module.default ?? module.View;
  if (!boot.channel && typeof Component !== 'function' && !(Component && typeof Component === 'object' && '$$typeof' in Component)) {
    throw Error('Missing UI contribution');
  }
  const subscribers = new Set<() => void>();
  const waiters = new Map<number, { resolve: (value: unknown) => void; reject: (error: Error) => void }>();
  const callbacks = new Map<number, (...args: unknown[]) => unknown>();
  const actions = new Map<string, number>();
  let seq = 0;
  let scope: PluginScope = boot.scope;
  const send = (method: string, ...args: unknown[]) => port.postMessage({method,args});
  function request<T>(method:string,...args:unknown[]): Promise<T> {
    const id = ++seq;
    return new Promise<T>((resolve, reject) => {
      waiters.set(id,{resolve: value => resolve(value as T),reject});
      port.postMessage({method,args,id});
    });
  }
  const t = (key:string, params?:Record<string,string|number>) =>
    lookupMessage(messages,scope.locale,key,params)
      ?? lookupMessage({en:EN_DICTIONARY,'zh-CN':ZH_CN_DICTIONARY},scope.locale,key,params) ?? key;
  let pendingToken: number | undefined;
  const pending: Pick<PluginUiSdk['ui'],'onPendingNotice'|'refreshPendingNotices'|'showingPendingNotices'> =
    boot.surface !== 'views' || (boot.channel && boot.channel !== 'agent') ? {} : {
      onPendingNotice(open) {
        if (pendingToken) callbacks.delete(pendingToken);
        const token = pendingToken = ++seq;
        callbacks.set(token,(id,revision)=>open(id as string,revision as number));
        send('pendingListen',token);
        return () => {
          if (pendingToken !== token) return;
          pendingToken = undefined;
          callbacks.delete(token);
          send('pendingStop',token);
        };
      },
      refreshPendingNotices() { if (pendingToken) send('pendingRefresh',pendingToken); },
      showingPendingNotices(ids) { if (pendingToken) send('pendingVisible',pendingToken,ids); },
    };
  const sdk: PluginUiSdk = {
    pluginId:boot.plugin, execution:boot.execution,
    scope:{getSnapshot:() => scope, subscribe:fn => { subscribers.add(fn); return () => subscribers.delete(fn); }},
    ui:{
      ...pending,
      Markdown:MarkdownBody, translate:t, navigate:id => send('navigate',id), notify:text => send('notify',text),
      publishNotice(input) {
        const {action,...notice} = input;
        const previous = actions.get(notice.id);
        if (previous) callbacks.delete(previous);
        actions.delete(notice.id);
        if (action) {
          const token = ++seq;
          callbacks.set(token,action.run);
          actions.set(notice.id,token);
          send('publish',{...notice,action:{id:action.id,label:action.label,token}});
        } else send('publish',notice);
      },
      withdrawNotice(id,reason) {
        const token = actions.get(id);
        if (token) callbacks.delete(token);
        actions.delete(id);
        send('withdraw',id,reason);
      },
    },
    auth:{getPrincipal:() => boot.principal},
    commands:{
      available:name => boot.commands.includes(name),
      execute:(name, args) => request('command',name,args),
    },
    routes:guestRoutes(request,send,boot.plugin === 'agistack.skills-rules'),
    assets:{url:() => { throw Error('Unavailable asset'); }},
    events:{
      publish:(name,payload) => request('event',name,payload),
      subscribe:(name,listener) => {
        const id = ++seq;
        callbacks.set(id,value => listener(value as Parameters<typeof listener>[0]));
        send('subscribe',id,name);
        return () => { callbacks.delete(id);send('unsubscribe',id); };
      },
    },
    settings:{get:() => request('get'),update:config => request('update',config)},
  };
  const env:GuestEnvironment = {
    boot,module,sdk,render,getState:()=>boot.channelState,
    send:(method,...args)=>send('channel',method,args),
    request:(method,...args)=>request('channel',method,args),
  };
  const transport = boot.channel === 'agent' ? guestAgentTransport(request,send) : undefined;
  const extension:GuestExtension | undefined = boot.channel?.startsWith('agent') ? agentGuest(env,transport)
    : boot.channel === 'workspace' ? workspaceGuest(env)
    : boot.channel === 'layout' ? layoutGuest(env) : undefined;
  const View = extension?.Component ?? Component;
  if (!View || (boot.channel && !extension?.Component)) return send('incompatible');
  const planBridge = plan ? guestPlan(send,request) : undefined;
  const tabBody = boot.slot === 'rightbar.tab.body';
  if (tabBody) window.addEventListener('keydown',event=>{
    if (event.defaultPrevented || event.isComposing || !event.isTrusted || !(event.ctrlKey || event.metaKey) ||
        event.target instanceof Element && event.target.closest('textarea,input,[contenteditable=true],[role=textbox]')) return;
    const {altKey,shiftKey,metaKey,ctrlKey,key,code}=event;
    if (!((shiftKey || altKey) && code==='KeyT' || altKey && ['KeyS','KeyW','ArrowLeft','ArrowRight'].includes(code))) return;
    event.preventDefault();
    send('panelShortcut',{altKey,shiftKey,metaKey,ctrlKey,key,code});
  });
  const tabUpdate=(value:unknown)=>send('panelUpdate',value);
  const standalone = boot.providerPort === 'StandaloneProvider';
  if ((standalone || boot.props.indicator !== undefined) && (ui?.provider || ui?.ports?.version !== 1 ||
    typeof ui.ports.bindings?.StandaloneProvider !== 'function')) return send('incompatible');
  const page = standalone ? guestPage(request,send) : undefined;
  const restore = page && pageFocus(send,()=>boot.props);
  const pickWorkspace = () => request<string|null>('pickWorkspace');
  const selector = isSelector ? selectorSurface(root,send) : undefined;
  let selectorVersion = 0;
  const registerCloseGuard = boot.surface === 'settings' ? guestEditor(send) : undefined;
  const providerUi = bindings ? {...ui,ports:{version:1,bindings}} : ui;
  const { Provider, reconnect } = guestProvider(providerUi,boot.providerPort,sdk,boot.props.canOpen === true,page);
  const { Hydration, hydrate } = guestHydration(ui,boot.hydrationPort,sdk);
  if (boot.hydrationPort || (plan && boot.props.planRole === 'controller')) send('labels',ui?.translations);
  const app = createRoot(root, {onUncaughtError:() => send('failed')});
  const reportIssue = (kind:'read'|'write',active:boolean)=>send('reportIssue',kind,active);
  const open = () => send('open');
  let activeAction:number | undefined;
  const focus = () => { if (activeAction) send('focus',activeAction); };
  // A fresh Outlet component on each scope update would remount its
  // children, dropping focused inputs, selection, files and scroll state.
  const Outlet:import('@agistack/plugin-ui-sdk').UiSurface['Outlet'] =
    extension?.Outlet ?? (({children,fallback}) => children ?? fallback ?? null);
  function render() {
    document.documentElement.lang = scope.locale;
    const host = {onNotify:sdk.ui.notify,onNavigateView:sdk.ui.navigate,
      onCloseView:()=>send('close'),onOpenSettings:(category:string) => send('settings',category)};
    const props = { ...boot.props, sdk, planPort:planBridge?.port, config:boot.config, host, portalTarget:root, sessionId:scope.sessionId,
      ...(boot.props.canOpen ? {open} : {}),
      ...(selector && boot.props.canManageModels ? {onOpenModelsSettings:()=>send('manageModels')} : {}),
      ...(boot.props.canRescan ? {rescan:()=>request('rescan')} : {}),
      ...(boot.props.canCountWorkflows ? {countWorkflows:()=>request('countWorkflows')} : {}),
      ...(page && boot.props.canPickWorkspace ? {pickWorkspace} : {}),
      ...(boot.surface === 'slot' ? {props:{...boot.props,sessionId:scope.sessionId,
        ...(tabBody || boot.slot==='rightbar.tab.title' ? {update:tabUpdate} : {}),
        ...(boot.props.canFocus ? {focus} : {})}} : {}),
      ...(boot.surface === 'settings' ? {reportIssue,registerCloseGuard,onRefreshAssembly:()=>request('refreshAssembly')} : {}),
      onSave:(plugin:string, value:unknown) => request('save',plugin,value), onClose:host.onCloseView,
      onReloadConfig:boot.props.canReload ? ()=>request('reload') : undefined,
      onPatch:boot.props.canPatch ? (changes:unknown)=>request('patch',changes) : undefined };
    app.render(<UiSurfaceProvider value={{
      i18n:{locale:scope.locale,t,formatDuration:ms=>formatDuration(scope.locale,ms),formatRelativeTime:ms=>formatRelativeTime(scope.locale,ms)},
      Outlet,
    }}><PluginSdkProvider sdk={sdk}><Provider key={selectorVersion}>
      <Hydration />
      {boot.props.viewMounted !== false && <View {...props}/>}
    </Provider></PluginSdkProvider></UiSurfaceProvider>);
  }
  port.onmessage = ({data}) => {
    if (data.type === 'agentTransport' && transport) transport.receive(data);
    else if (data.type === 'channel') extension?.receive?.(data.data);
    else if (data.type === 'state') {
      boot.channelState = data.state;
      render();
    } else if (data.type === 'plan' && planBridge) {
      void planBridge.execute(data.id,data.method,data.args);
    } else if (data.type === 'scope') {
      scope = data.scope;
      document.documentElement.dataset.theme = data.theme;
      subscribers.forEach(fn => fn());
      render();
    } else if (data.type === 'dismissPopup') {
      selector?.dismiss();
    } else if (data.type === 'popupBounds') {
      selector?.bounds(data.offset,data.trigger);
    } else if (data.type === 'invalidateSelector' && selector) {
      selectorVersion++;
      render();
    } else if (data.type === 'fields') {
      boot.props = data.props;
      render();
      restore?.();
    } else if (data.type === 'hydrate') {
      hydrate(data.tool,data.session);
    } else if (data.type === 'reconnect') {
      reconnect();
    } else if (data.type === 'pending') {
      const callback = pendingToken === data.token && callbacks.get(data.token);
      if (callback) void Promise.resolve().then(() => callback(...data.args)).then(
        () => send('pendingResult',data.token,data.request,true),
        () => send('pendingResult',data.token,data.request,false),
      );
    } else if (data.type === 'call') {
      const callback = callbacks.get(data.token);
      if (callback) void Promise.resolve().then(() => {
        activeAction = data.token;
        try { return callback(...data.args); } finally { activeAction = undefined; }
      }).catch(() => send('failed'));
    } else {
      const waiter = waiters.get(data.id);
      waiters.delete(data.id);
      if (data.error) waiter?.reject(Object.assign(Error('Plugin request failed'),{status:data.status,failure:data.failure}));
      else waiter?.resolve(data.result);
    }
  };
  render();
  if (boot.inline && !selector) new ResizeObserver(() => send('width',root.scrollWidth)).observe(root);
  if (plan && (boot.props.planRole === 'review' || boot.props.planRole === 'todos')) {
    root.style.height = 'max-content';
    new ResizeObserver(()=>send('height',root.offsetHeight)).observe(root);
  }
  if (boot.channel === 'agent-preferences') observePreferencesHeight(root, send);
  send('ready');
}

// Only the original sandbox document can receive the boot payload.
if (window.origin === 'null' && parent !== window && location.hash) {
  const {port1,port2} = new MessageChannel();
  connectGuest(port1,mount);
  parent.postMessage({type:'agistack:frame-ready', instance:location.hash.slice(1)}, '*', [port2]);
}
