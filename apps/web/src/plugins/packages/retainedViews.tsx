import { useMemo, useState, type ComponentType } from 'react';
import type { HostRuntimeBridgeApi, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { Messages } from './translations';

type FrameProps = {
  sdk:PluginUiSdk;
  onReconnect?:HostRuntimeBridgeApi['onReconnect'];
  viewMounted?:boolean;
  [key:string]:unknown;
};
export type RetainedView = {
  id:string;
  view:string;
  key:string;
  Component:ComponentType<FrameProps>;
  mountWhenVisible?:boolean;
  props?:Record<string,unknown>;
};

export function retainedView(
  entry:{id:string;loaded?:{component?:unknown};lease?:UiLeaseDto},
  name:string,
  options?:Pick<RetainedView,'mountWhenVisible'|'props'>,
): RetainedView | undefined {
  if (!entry.loaded?.component || !entry.lease) return;
  return {id:entry.id, view:entry.id + ':' + name, key:entry.lease.lease_id,
    Component:entry.loaded.component as ComponentType<FrameProps>, ...options};
}

export function RetainedViews({views,active,makeSdk,onReconnect}:{
  views:RetainedView[];
  active:string;
  makeSdk:(id:string)=>PluginUiSdk;
  onReconnect:HostRuntimeBridgeApi['onReconnect'];
}) {
  return views.map(({id,view,key,Component,mountWhenVisible,props}) => (
    <div key={key} className="workspace-body" style={{display:active === view ? 'flex' : 'none'}}>
      <Component {...props} sdk={makeSdk(id)} onReconnect={onReconnect}
        viewMounted={!mountWhenVisible || active === view} />
    </div>
  ));
}

// Keep the callback map stable across navigation. A late frame consumes a
// single invalidation for the current session, never its predecessor's data.
export function toolHydration(tool:string) {
  type Listener = (tool:string,session:string)=>void;
  let listener:Listener | undefined;
  let pending:string | undefined;
  const tools = new Map([[tool, async (session:string) => {
    if (!listener) pending = session;
    else listener(tool,session);
  }]]);
  return {
    useDeliverablesHydration:() => tools,
    onHydrate(next:Listener) {
      listener = next;
      if (pending) next(tool,pending);
      pending = undefined;
      return () => { if (listener === next) listener = undefined; };
    },
  };
}

// Guest translations only name the tabs in its own authorized manifest.
// Never add arbitrary guest-supplied keys to the shell's dictionary.
export function tabMessages(lease:Pick<UiLeaseDto,'assembly'|'plugin_id'>,input:unknown):Messages {
  const keys = new Set((lease.assembly.slots ?? []).filter(slot => slot.plugin_id === lease.plugin_id &&
    slot.slot === 'rightbar.tab.body').flatMap(slot => [slot.title,slot.description]));
  const messages:Record<string,Record<string,string>> = {};
  if (!input || typeof input !== 'object') return messages;
  for (const locale of ['en','zh-CN']) {
    const values = (input as Record<string,unknown>)[locale];
    if (!values || typeof values !== 'object') continue;
    const labels:Record<string,string> = Object.create(null);
    for (const key of keys) {
      const text = (values as Record<string,unknown>)[key];
      if (key.startsWith('rightbar.') && typeof text === 'string' && text.length <= 160) labels[key] = text;
    }
    messages[locale] = labels;
  }
  return messages;
}

export function useChangesView(lease?:UiLeaseDto) {
  const [dictionary,setDictionary] = useState<{lease:UiLeaseDto; labels:Messages}>();
  const hydration = useMemo(() => lease && toolHydration('present_deliverable'),[lease]);
  const props = useMemo(() => lease && ({
    hydrationPort:'useDeliverablesHydration', onHydrate:hydration?.onHydrate,
    onLabels:(labels:unknown)=>setDictionary({lease, labels:tabMessages(lease,labels)}),
  }), [lease,hydration]);
  return {hydration,props,labels:dictionary && dictionary.lease === lease ? dictionary.labels : undefined};
}
