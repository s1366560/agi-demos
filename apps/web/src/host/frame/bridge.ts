import type { PluginUiSdk, PluginNotice } from '@agistack/plugin-ui-sdk';
import { parsePluginNotice } from '../notifications/noticeSchema';
import { pendingViewClient } from '../notifications/pending';
import { maxRecords } from '../notifications/pendingSource';
import { validateEventTopicPattern } from '@/services/hostEventStream';
import { skillsFrame } from './skillsPage';
import { invalidateSelectors } from './editorChannel';
import { frameError, frameRoutes } from './frameRoutes';
import { agentTransport } from './agentTransport';
import { frameGestures } from './gesture';
import type { FrameBoot } from './types';

type Props = Record<string,unknown>;
type Channel = {
  sdk: PluginUiSdk;
  surface: FrameBoot['surface'];
  name: string;
  props: () => Props;
  fail: () => void;
  slot?: string;
  channel?:string;
  endpoint?:(method:unknown,args:unknown,gesture:boolean)=>unknown;
  planEvent?:(event:unknown,value:unknown,ok?:unknown)=>void;
  fit?:(height:number)=>void;
  ready?:()=>void;
  gesture?: () => boolean;
  incompatible?: () => void;
  popup?: (height:number)=>void;
  guard?: (state:unknown)=>void;
  width: (value:number) => void;
  send: (value:unknown) => void;
};

function validId(value:unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0;
}

function eventName(raw:unknown) {
  if (typeof raw !== 'string' || /^(?:wire|host)(?:\.|$)/i.test(raw.trim()) || raw.includes('*')) throw Error();
  return validateEventTopicPattern(raw);
}

function record(input:unknown): input is Record<string,unknown> {
  return !!input && typeof input === 'object' && !Array.isArray(input);
}

export function connectFrame({sdk, surface, name, channel, endpoint, props, fail, width, send, planEvent, fit, ready, slot, gesture, incompatible, popup, guard}: Channel, port:MessagePort, signal:AbortSignal) {
  const subscriptions = new Map<number,()=>void>();
  const skills = skillsFrame(sdk,surface,name,signal);
  const transport = channel === 'agent' && surface === 'views' && name === 'chat' &&
    sdk.pluginId === 'agistack.agent-runtime' ? agentTransport(sdk,signal,send,gesture) : undefined;
  const route = frameRoutes(skills ? {...sdk,routes:skills.routes} : sdk,signal);
  const notices = new Map<string,string>();
  let focusGrant:{token:unknown;until:number} | undefined;
  let labelsReceived = false;
  const prefix = crypto.randomUUID() + '/';
  const pending = surface === 'views' && (!channel || channel === 'agent') ? pendingViewClient(sdk.ui,sdk.pluginId+':'+name) : undefined;
  let listener: {token:number; stop:()=>void} | undefined;
  let refresh: number | undefined;
  let request = 0;
  let complete: ((ok:boolean)=>void) | undefined;
  // A failed read should leave the record available. Return only the outcome
  // of this user gesture to the bell, never guest-provided error text.
  function openRecord(token:number,id:string,revision:number) {
    if (signal.aborted || listener?.token !== token) return;
    complete?.(true);
    return new Promise<void>((resolve,reject)=>{
      const timer = window.setTimeout(()=>finish(false),30000);
      function finish(ok:boolean) {
        window.clearTimeout(timer);
        complete = undefined;
        if (ok) resolve();
        else reject(Error('Pending record unavailable'));
      }
      complete = finish;
      send({type:'pending',token,request:++request,args:[id,revision]});
    });
  }
  function stopListening() {
    complete?.(true);
    window.clearTimeout(refresh);
    refresh = undefined;
    listener?.stop();
    listener = undefined;
  }
  function invoke(name:string,...args:unknown[]) {
    const callback = props()[name];
    if (typeof callback !== 'function') throw Error();
    return callback(...args);
  }
  function publish(value: unknown) {
    if (!record(value) || notices.size >= 64 && !notices.has(String(value.id))) return;
    const action = value.action;
    if (action !== undefined && (!record(action) || !validId(action.token))) return;
    const token = record(action) && action.token;
    const notice: PluginNotice | undefined = parsePluginNotice({ ...value, action: action && {
      id: action.id, label:action.label, run:() => {
        if (surface === 'slot' && action.id === 'open_record' && typeof props().focus === 'function') {
          focusGrant = {token,until:performance.now()+1500};
        }
        send({type:'call',token,args:[]});
      },
    }});
    if (!notice || notice.id.length > 450) return;
    if (skills?.publish(notice)) return;
    const id = prefix + notice.id;
    notices.set(notice.id,id);
    sdk.ui.publishNotice?.({...notice,id});
  }
  async function dispatch(method:string, args:unknown[]) {
    const [a,b,c] = args;
    switch (method) {
      case 'failed': return fail();
      case 'agentTransport': if (transport) return transport(args); break;
      case 'channel': if (channel && endpoint) return endpoint(a,b,!!gesture?.()); break;
      case 'popup': if (typeof a === 'number') popup?.(a); return;
      case 'guard': if (surface === 'settings') guard?.(a); return;
      case 'manageModels':
        if (popup && gesture?.() && typeof props().onOpenModelsSettings === 'function') {
          popup(0);
          return invoke('onOpenModelsSettings');
        }
        break;
      case 'incompatible': return (incompatible ?? fail)();
      case 'settings': {
        const {host,visible} = props();
        if (surface === 'views' && visible === true && gesture?.() && (a === 'network' || a === 'models' || a === 'general') &&
            record(host) && typeof host.onOpenSettings === 'function') return host.onOpenSettings(a);
        break;
      }
      case 'indicator': case 'recovery': case 'modal': case 'changes': case 'pickWorkspace': case 'copyDiagnostic':
        if (surface === 'views' && sdk.execution) return invoke('pageServices',method,args,!!gesture?.(),signal);
        break;
      case 'ready': return ready?.();
      case 'height': if (typeof a === 'number' && Number.isFinite(a)) fit?.(Math.ceil(a)); return;
      case 'planEvent': return planEvent?.(a,b,c);
      case 'planInvoke':
        if (sdk.pluginId === 'agistack.plan-todo' && surface === 'slot' && slot === 'rightbar.tab.body' &&
            typeof a === 'string' && gesture?.()) return invoke('planInvoke',...args);
        break;
      case 'labels': {
        if ((surface !== 'views' && !planEvent) || labelsReceived || typeof props().onLabels !== 'function') break;
        labelsReceived = true;
        return invoke('onLabels',a);
      }
      case 'panelUpdate':
        if ((slot==='rightbar.tab.body' || slot==='rightbar.tab.title') && record(a) && typeof props().update==='function')
          return invoke('update',{title:typeof a.title==='string' ? a.title:undefined,
            contentId:typeof a.contentId==='string' ? a.contentId:undefined,params:record(a.params)?a.params:undefined});
        break;
      case 'panelShortcut':
        if (slot==='rightbar.tab.body' && gesture?.() && props().visible === true && record(a) &&
          (a.ctrlKey===true || a.metaKey===true) && typeof a.code==='string' && typeof a.key==='string' &&
          ['KeyT','KeyW','KeyS','ArrowLeft','ArrowRight'].includes(a.code) && typeof props().shortcut==='function')
          return invoke('shortcut',a);
        break;
      case 'focus': {
        // An approved action may return to its own tab once. The guest
        // never chooses a target or receives the layout controller.
        if (focusGrant && focusGrant.token === a && performance.now() <= focusGrant.until) {
          focusGrant = undefined;
          return invoke('focus');
        }
        break;
      }
      case 'width': if (typeof a === 'number' && Number.isFinite(a)) width(a); return;
      case 'publish': return publish(a);
      case 'pendingListen': {
        if (!validId(a) || !pending?.onPendingNotice || listener?.token === a) return;
        stopListening();
        const stop = pending.onPendingNotice((id,revision) => openRecord(a,id,revision));
        listener = { token:a,stop };
        return;
      }
      case 'pendingStop': if (listener && a === listener.token) stopListening(); return;
      case 'pendingResult': {
        if (listener && a === listener.token && b === request && typeof c === 'boolean') complete?.(c);
        return;
      }
      case 'pendingVisible': {
        if (listener && a === listener.token && Array.isArray(b) && b.length <= maxRecords &&
            b.every(id=>typeof id === 'string' && id.length <= 510)) pending?.showingPendingNotices?.(b);
        return;
      }
      case 'pendingRefresh': {
        // Guest messages can only invalidate the host's own GET source. Coalesce
        // bursts and never replay an invalidation after the view has gone away.
        if (listener && a === listener.token && refresh === undefined) {
          refresh = window.setTimeout(()=>{
            refresh = undefined;
            if (!signal.aborted && listener?.token === a) pending?.refreshPendingNotices?.();
          },500);
        }
        return;
      }
      case 'withdraw': {
        if (typeof a !== 'string' || b !== undefined && b !== 'resolved' && b !== 'removed') break;
        const id = notices.get(a);
        if (id) sdk.ui.withdrawNotice?.(id,b);
        notices.delete(a);
        return;
      }
      case 'notify': if (typeof a === 'string') sdk.ui.notify(a); return;
      case 'navigate':
        if (typeof a === 'string' && a.startsWith(sdk.pluginId+':')) sdk.ui.navigate(a);
        else if (surface === 'slot' && name === 'WorkflowPanel' && sdk.pluginId === 'agistack.workflows' &&
                 a === 'agistack.orchestration:schedules' && typeof props().open === 'function') invoke('open');
        return;
      case 'open': if (surface === 'slot') return invoke('open'); break;
      case 'close': {
        if (surface === 'settings') return invoke('onClose');
        const host = props().host;
        if (surface === 'views' && props().visible !== false && record(host) && typeof host.onCloseView === 'function') return host.onCloseView();
        break;
      }
      case 'reportIssue': {
        if (surface === 'settings' && (a === 'read' || a === 'write') && typeof b === 'boolean') {
          return invoke('reportIssue',a,b);
        }
        break;
      }
      case 'refreshAssembly':
        if (surface === 'settings') {
          invalidateSelectors(sdk);
          return invoke('onRefreshAssembly');
        }
        break;
      case 'get': return sdk.settings.get();
      case 'update': if (record(a)) return sdk.settings.update(a); break;
      case 'save': if (a === sdk.pluginId && record(b)) return invoke('onSave',a,b); break;
      case 'patch': if (record(a)) return invoke('onPatch',a); break;
      case 'reload': return invoke('onReloadConfig');
      case 'event': if (record(b)) return sdk.events.publish(eventName(a),b); break;
      case 'subscribe': {
        if (!validId(a) || subscriptions.has(a) || subscriptions.size >= 16) break;
        subscriptions.set(a,sdk.events.subscribe(eventName(b), frame => send({type:'call',token:a,args:[frame]})));
        return;
      }
      case 'unsubscribe': if (validId(a)) {subscriptions.get(a)?.(); subscriptions.delete(a);} return;
      case 'command':
        if (typeof a === 'string' && sdk.commands.available(a) && (b === undefined || record(b))) {
          return sdk.commands.execute(a,b);
        }
        break;
      case 'skillsScan': if (skills) return skills.scan(); break;
      case 'rescan':
        if (skills?.slot && slot === 'workspace.resources' && sdk.execution && gesture?.() && typeof props().rescan === 'function') {
          return skills.write(async () => { await invoke('rescan'); });
        }
        break;
      case 'countWorkflows':
        if (skills?.slot && slot === 'workspace.resources' && sdk.execution && typeof props().countWorkflows === 'function') {
          const count = await invoke('countWorkflows');
          if (Number.isSafeInteger(count) && count >= 0) return count;
        }
        break;
      case 'blob': case 'pagination':
      case 'stream': case 'eventSource': case 'next': case 'stop':
      case 'fetch': case 'cancel': return route(method,args);
    }
    throw Error('Unsupported frame request');
  }
  const deliver=frameGestures(signal,gesture);
  port.onmessage = ({data}) => {
    if (signal.aborted || !record(data) || typeof data.method !== 'string' || !Array.isArray(data.args)) return;
    const {id,method,args}=data;
    const reject=(error:unknown)=>{
      if (validId(id)) send({id,...frameError(error,transport && method==='fetch' ? args[1] : undefined)});
    };
    deliver(method,args[0],()=>{
      void dispatch(method,args).then(result => {
        if (validId(id)) send({id,result});
      }).catch(reject);
    },()=>reject(Error()));
  };
  signal.addEventListener('abort', () => {
    port.close();
    if (surface === 'views' && typeof props().onPageClosed === 'function') invoke('onPageClosed');
    stopListening();
    for (const stop of subscriptions.values()) stop();
    for (const id of notices.values()) sdk.ui.withdrawNotice?.(id);
  },{once:true});
}
