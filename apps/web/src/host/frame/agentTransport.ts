import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { ClientWireCommand } from '@/generated/ClientWireCommand';
import { AgiStackWsClient } from '@/services/httpBase';
import { principalPermission } from '../principalPermission';

function integer(value:unknown):value is number {
  return typeof value==='number' && Number.isSafeInteger(value) && value>=0;
}

function id(value:unknown):value is string {
  return typeof value==='string' && value.length>0 && value.length<=128 &&
    !/^(?:tenant:)|[\s\p{Cc}/\\]|\.\./iu.test(value) && new TextEncoder().encode(value).length<=128;
}

// Rebuild the generated command from known fields. The frame has no way to
// choose a transport URL, forward credentials or enqueue unjournaled writes.
function command(value:unknown):ClientWireCommand|undefined {
  if (!value || typeof value!=='object') return;
  const c=value as ClientWireCommand;
  const {type,session_id}=c;
  if (!id(session_id)) return;
  if (type==='subscribe') {
    if (c.after_seq==null || integer(c.after_seq)) return {type,session_id,after_seq:c.after_seq};
    return;
  }
  if (typeof c.operation_id!=='string' || !/^[A-Za-z0-9_-]{1,128}$/.test(c.operation_id)) return;
  const base={session_id,operation_id:c.operation_id};
  if (type==='send_message') {
    const {message,preset_id,attachment_ids}=c;
    if (typeof message==='string' && (typeof preset_id==='string' || preset_id===null)
      && Array.isArray(attachment_ids) && attachment_ids.every(id)) {
      return {...base,type,message,preset_id,attachment_ids};
    }
    return;
  }
  const {expected_turn}=c;
  if (expected_turn!==undefined && !integer(expected_turn)) return;
  if (type==='cancel') return {...base,type,expected_turn};
  if (type==='steer' && typeof c.message==='string') return {...base,type,message:c.message,expected_turn};
  if (type==='resolve_approval') {
    const {call_id,decision,text,expected_approval_ms}=c;
    if (typeof call_id==='string' && typeof decision==='string' && (text===null || typeof text==='string')
      && (expected_approval_ms===undefined || integer(expected_approval_ms))) {
      return {...base,type,expected_turn,call_id,decision,text,expected_approval_ms};
    }
  }
}

function mediaPath(path:unknown):path is string {
  if (typeof path!=='string' || path.length>2048) return false;
  const match=/^\/attachments\/([^/?#]+)$|^\/sessions\/([^/?#]+)\/export\?format=(md|jsonl)$/.exec(path);
  return !!match && id(decodeURIComponent(match[1] ?? match[2]));
}

function save(file:Blob,name:string) {
  // Never open an untrusted media type inside the privileged document.
  const url=URL.createObjectURL(file.slice(0,file.size,'application/octet-stream'));
  try {
    const link=document.createElement('a');
    link.href=url;
    link.download=name.replace(/[/\\\p{Cc}\u202a-\u202e\u2066-\u2069]/gu,'_');
    link.click();
  } finally {
    window.setTimeout(()=>URL.revokeObjectURL(url),1000);
  }
}

// One real client per active chat document. The Host owns its ticket, retry
// policy and identity. The server still authorizes each session and command.
export function agentTransport(sdk:PluginUiSdk, signal:AbortSignal, notify:(value:unknown)=>void, gesture?:()=>boolean) {
  let client:AgiStackWsClient|undefined;
  let generation=0;
  let last=0;
  let downloading=false;
  function owner() {
    const user=sdk.auth.getPrincipal();
    if (!user || !principalPermission(user,sdk.pluginId+':read')) return;
    return JSON.stringify([user.tenant_id,user.project_id,user.user_id]);
  }
  const initial=owner();
  const close=()=>{
    const previous=client;
    client=undefined;
    previous?.close();
  };
  signal.addEventListener('abort',close,{once:true});
  const current=()=>{
    if (!signal.aborted && initial && initial===owner()) return true;
    close();
    return false;
  };
  return async ([method,a,b,c]:unknown[])=>{
    if (!current()) {
      if (method==='send') return false;
      throw Error();
    }
    if (method==='copy' && gesture?.() && typeof a==='string' && a.length>0 && a.length<=4*1024*1024) {
      return navigator.clipboard.writeText(a);
    }
    if (method==='download' && gesture?.() && !downloading && mediaPath(a) &&
      typeof b==='string' && b.length>0 && b.length<=1024 && sdk.routes.fetchBlob) {
      downloading=true;
      try {
        const file=await sdk.routes.fetchBlob(a,signal);
        if (!current()) throw Error();
        return save(file,b);
      } finally { downloading=false; }
    }
    if (!integer(a)) throw Error();
    if (method==='connect' && a>generation) {
      close();
      generation=a;
      last=0;
      const forward=(data:object)=>{
        if (client && generation===a && current()) notify({type:'agentTransport',socket:a,...data});
      };
      client=new AgiStackWsClient(frame=>forward({frame}),online=>forward({online}));
      client.connect();
      return;
    }
    if (method==='close' && generation===a) return close();
    if (method==='send') {
      if (a!==generation || !client || !integer(b) || b<=last) return false;
      last=b;
      const wire=command(c);
      if (!wire || (wire.type!=='subscribe' && !principalPermission(sdk.auth.getPrincipal(),sdk.pluginId+':write'))) return false;
      return client.send(wire);
    }
    throw Error();
  };
}
