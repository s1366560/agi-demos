import type { LocalOperation,PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { recoveryStore } from '../useRecoveryStore';

function bounded(value:unknown,limit:number):string {
  if (typeof value!=='string' || value.length>limit) throw Error('Invalid recovery field');
  return value;
}

function operation(input:unknown):LocalOperation {
  const data=input as LocalOperation;
  if (!data?.id || !['approval','send','steer','cancel','remote'].includes(data.kind)) throw Error();
  const out:LocalOperation={id:bounded(data.id,128),kind:data.kind};
  if (data.text!==undefined) out.text=bounded(data.text,262144);
  if (data.turn!==undefined) {
    if (!Number.isSafeInteger(data.turn) || data.turn<0) throw Error();
    out.turn=data.turn;
  }
  if (data.attachmentIds!==undefined) {
    if (!Array.isArray(data.attachmentIds) || data.attachmentIds.length>256) throw Error();
    out.attachmentIds=data.attachmentIds.map(id=>bounded(id,256));
  }
  if (data.preset!==undefined) out.preset=data.preset===null?null:bounded(data.preset,256);
  return out;
}

export function agentRecovery(sdk:PluginUiSdk,[method,session,data,clear]:unknown[]) {
  const p=sdk.auth.getPrincipal();
  if (!p?.tenant_id || !p.user_id || sdk.pluginId!=='agistack.agent-runtime') throw Error();
  const owner=JSON.stringify([p.tenant_id,p.user_id,p.project_id??'default']);
  const key=bounded(session,512);
  const store=recoveryStore(owner,sdk.pluginId,key,true);
  switch (method) {
    case 'load':return store.load();
    case 'draft':return store.saveDraft(bounded(data,262144));
    case 'remember':return store.remember(operation(data),clear===true);
    case 'forget':return store.forget(bounded(data,128));
    default:throw Error('Unknown recovery method');
  }
}
