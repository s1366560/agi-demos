import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
import type { Request, Send } from './guestRoutes';

// Only a successful reply from the real socket confirms transmission. Closing
// the page or losing the reply leaves the operation for read-only recovery.
export function guestAgentTransport(request:Request, send:Send) {
  let generation=0;
  let active:{id:number;frame:(frame:ServerWireFrame)=>void;status:(online:boolean)=>void;close:()=>void}|undefined;
  const createSocket:AgentPorts['createSocket'] = (frame,status)=>{
    let id=0;
    let sequence=0;
    const pending=new Set<()=>void>();
    function close() {
      if (active?.id!==id) return;
      active=undefined;
      pending.forEach(cancel=>cancel());
      send('agentTransport','close',id);
    }
    return {
      connect() {
        if (active?.id===id) return;
        active?.close();
        id=++generation;
        active={id,frame,status,close};
        send('agentTransport','connect',id);
      },
      close,
      send(command) {
        if (active?.id!==id) return false;
        return new Promise<boolean>(resolve=>{
          const cancel=()=>finish(false);
          const timer=window.setTimeout(cancel,10000);
          function finish(ok:boolean) {
            pending.delete(cancel);
            window.clearTimeout(timer);
            resolve(ok);
          }
          pending.add(cancel);
          void request<boolean>('agentTransport','send',id,++sequence,command)
            .then(ok=>finish(ok===true),cancel);
        });
      },
    };
  };
  const media:NonNullable<AgentPorts['media']>={
    copyText:text=>request('agentTransport','copy',text),
    download:(path,name)=>request('agentTransport','download',path,name),
  };
  function receive(value:unknown) {
    if (!active || !value || typeof value!=='object') return;
    const data=value as {socket?:unknown;online?:unknown;frame?:ServerWireFrame};
    if (data.socket!==active.id) return;
    if (typeof data.online==='boolean') active.status(data.online);
    else if (data.frame) active.frame(data.frame);
  }
  return {createSocket,media,receive};
}
