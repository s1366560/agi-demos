import { useCallback, useLayoutEffect, useMemo, useRef, useState, type ComponentType } from 'react';
import { BackgroundFailure } from '../notifications/NotificationCenter';
import type { HostRuntimeBridgeApi, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useTheme } from '@/theme/themeRuntime';
import { useI18n } from '@/i18n/localeRuntime';
import type { FrameBoot } from './types';
import { composerHeight, composerPopup, composerSlot } from './composerPopup';
import { editorGuard, subscribeSelector } from './editorChannel';
import { endpoint, type FrameChannel } from './channel';
import { connectFrame } from './bridge';

type Descriptor = Pick<FrameBoot,'entry'|'resources'|'surface'|'name'|'config'> & {
  version?: string;
  slot?: string;
  providerPort?: string;
};

function publicFields(child: Record<string,unknown>) {
  const fields: Record<string,unknown> = { canOpen: typeof child.open === 'function', canFocus:typeof child.focus === 'function',
    canPatch:typeof child.onPatch === 'function', canReload:typeof child.onReloadConfig === 'function',
    canManageModels:typeof child.onOpenModelsSettings === 'function', canRescan:typeof child.rescan === 'function', canCountWorkflows:typeof child.countWorkflows === 'function' };
  for (const key of ['section','canManageConfig','initialTarget','scope','id','params','visible','revision','viewMounted','indicator','canPickWorkspace','planRole','planSnapshot','draftMode']) {
    if (typeof child[key] !== 'function') fields[key] = child[key];
  }
  return fields;
}

export function frameComponent(descriptor: Descriptor, incompatible?:()=>void): ComponentType<{sdk:PluginUiSdk; onReconnect?:HostRuntimeBridgeApi["onReconnect"]}> {
  const {slot, surface, name} = descriptor;
  const selector = slot === composerSlot && descriptor.providerPort === 'LlmProvider' && surface === 'slot' && name === 'ActiveModelSelector';
  const inlineSlot = selector || !!slot && ['header.actions','rightbar.tab.title','composer.toolbar'].includes(slot);
  const decorative = slot === 'rightbar.tab.title' || slot === 'rightbar.guide';
  return function IsolatedModule({sdk,onReconnect,...child}: {
    sdk:PluginUiSdk; onReconnect?:HostRuntimeBridgeApi['onReconnect'];
  } & Record<string,unknown>) {
    const {t} = useI18n();
    const {resolved:theme} = useTheme();
    const [failed,setFailed] = useState(false);
    const plan = descriptor.providerPort === 'PlanSurface' && sdk.pluginId === 'agistack.plan-todo';
    const role = plan && typeof child.planRole === 'string' ? child.planRole : undefined;
    const inline = inlineSlot || role === 'mode';
    const inlineHeight = role==='mode' ? composerHeight.mode : slot==='composer.toolbar' ? composerHeight.toolbar : 26;
    const extension = child.channel as FrameChannel | undefined;
    const kind = extension?.kind;
    const preferences = kind === 'agent-preferences';
    const fit = role === 'review' || role === 'todos' || preferences;
    const [height,setHeight] = useState(preferences ? 260 : 0);
    const [width,setWidth] = useState(32);
    const [attempt,retry] = useState(0);
    const frame = useRef<HTMLIFrameElement>(null);
    const props = useRef(child);
    const sendState = useRef<()=>void>(()=>{});
    const currentTheme = useRef(theme);
    props.current = child;
    currentTheme.current = theme;
    const update = useRef<()=>void>(()=>{});
    const updateFields = useRef<()=>void>(()=>{});
    const revision = surface === 'settings' ? JSON.stringify([child.section,child.initialTarget]) : '';
    const instance = useMemo(() => crypto.randomUUID(), [sdk,attempt,onReconnect,kind]);
    useLayoutEffect(() => {
      const element = frame.current;
      if (!element) return;
      const lifetime = new AbortController();
      const {signal} = lifetime;
      const fail = () => {
        if (signal.aborted) return;
        lifetime.abort();
        setFailed(true);
      };
      // A port belongs to the document that created it, unlike WindowProxy
      // which survives navigation. Never transfer a ticket to a new document.
      let loaded = false;
      element.addEventListener('load', () => {
        if (loaded) fail();
        loaded = true;
      }, {signal});
      const timeout = window.setTimeout(fail, 20000);
      signal.addEventListener('abort', () => window.clearTimeout(timeout), { once:true });
      function connect(event: MessageEvent) {
        if (event.origin !== 'null' || event.source !== element?.contentWindow ||
            event.data?.type !== 'agistack:frame-ready' || event.data.instance !== instance ||
            event.ports.length !== 1) return;
        window.removeEventListener('message',connect);
        const port = event.ports[0];
        const send = (message: unknown) => { if (!signal.aborted) port.postMessage(message); };
        if (selector) subscribeSelector(sdk,signal,()=>send({type:'invalidateSelector'}));
        const guard = surface === 'settings' ?
          editorGuard(props.current.registerCloseGuard,signal,()=>t('settings.leave')) : undefined;
        const planController = role === 'controller'
          ? props.current.planChannel as ReturnType<typeof import('./planChannel').planChannel> : undefined;
        planController?.connect(send,signal);
        const read = () => props.current.channel as FrameChannel | undefined;
        connectFrame({
          channel:kind, endpoint:endpoint(kind,read),
          ready:()=>window.clearTimeout(timeout),
          planEvent:planController?.receive,
          fit:fit ? n=>setHeight(Math.max(0,Math.min(n,role === 'review' ? 500 : preferences ? 1200 : 260))) : undefined,
          guard, popup:selector ? composerPopup(element!,send,signal) : undefined,
          sdk, surface, name, slot, props:()=>props.current, fail, send, incompatible,
          gesture:()=> document.activeElement === element && navigator.userActivation.isActive,
          width:n=>setWidth(Math.max(16,Math.min(n+2,210))),
        },port,signal);
        const disconnect = descriptor.providerPort && onReconnect?.(() => send({type:'reconnect'}));
        if (disconnect) signal.addEventListener('abort', disconnect, {once:true});
        const stop = sdk.scope.subscribe(() => update.current());
        signal.addEventListener('abort',stop,{once:true});
        update.current = () => send({type:'scope',scope:sdk.scope.getSnapshot(),theme:currentTheme.current});
        const boot:FrameBoot = {
          hydrationPort:typeof props.current.hydrationPort === 'string' ? props.current.hydrationPort : undefined,
          channel:kind,channelState:read()?.state,
          ...descriptor, inline, type:'agistack:frame', plugin:sdk.pluginId, theme:currentTheme.current,
          props:publicFields(props.current), scope:sdk.scope.getSnapshot(), execution:sdk.execution,
          principal:sdk.auth.getPrincipal(),
          commands:['plan.open','workspace.openFile','capabilities.status','memory.distill'].filter(sdk.commands.available),
        };
        try { send(boot); } catch { fail(); return; }
        sendState.current = () => send({type:'state',state:read()?.state});
        read()?.connect?.(data=>send({type:'channel',data}),signal,element!);
        updateFields.current = () => send({type:'fields',props:publicFields(props.current)});
        if (boot.hydrationPort && typeof props.current.onHydrate === 'function') {
          const off = props.current.onHydrate((tool:string,session:string) => {
            if (sdk.scope.getSnapshot().sessionId === session) send({type:'hydrate',tool,session});
          });
          signal.addEventListener('abort',off,{once:true});
        }
      }
      window.addEventListener('message',connect,{signal});
      return () => {
        lifetime.abort();
        sendState.current = () => {};
        update.current = () => {};
        updateFields.current = () => {};
      };
    }, [sdk,instance,failed,onReconnect]);
    useLayoutEffect(() => sendState.current(),[extension?.state]);
    useLayoutEffect(() => update.current(),[theme]);
    useLayoutEffect(() => updateFields.current(),
      [revision,child.planSnapshot,child.draftMode,child.viewMounted,child.indicator,child.id,child.visible,child.revision,child.params,!!child.rescan,!!child.countWorkflows]);
    const restart = useCallback(() => {retry(n=>n+1);setFailed(false);}, []);
    if (failed) return <div role="alert" data-testid={`external-module-error-${sdk.pluginId}:${name}`}>
      {descriptor.providerPort && <BackgroundFailure source={sdk.pluginId} retry={restart} />}
      {t('notice.view')}
      <button className="btn sm" onClick={restart}>{t('auth.retry')}</button>
    </div>;
    const content = <iframe ref={frame} key={instance} title={name} sandbox="allow-scripts allow-forms" referrerPolicy="no-referrer"
      src={'/plugin-frame.html#'+instance} tabIndex={decorative ? -1 : undefined}
      data-channel={kind} data-plugin-frame={sdk.pluginId} data-lease={sdk.execution?.id} data-version={descriptor.version}
      data-slot={slot} data-plan-role={role} style={{
        border:0, pointerEvents:decorative?'none':undefined, display:'block', flex:inline || fit?'none':'1 1 auto',
        minHeight:slot === 'workspace.resources' ? 320 : surface === 'settings' && !inline && !fit ? 'min(240px, 100%)' : 0, minWidth:0, width:inline && !selector?width:'100%', height:inline?inlineHeight:fit?height:'100%', maxWidth:'100%',
        ...(selector ? {position:'absolute',bottom:0,left:0,width:'min(320px,100vw - 12px)',height:360,maxWidth:'none'} as const : {}),
      }} />;
    return selector ? <span style={{position:'relative',overflow:'clip',display:'inline-flex',flex:'0 1 auto',minWidth:42,
      maxWidth:'min(25cqw,160px)',width:160,height:composerHeight.model}}>{content}</span> : content;
  };
}
