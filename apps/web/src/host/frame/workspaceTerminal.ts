import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { AgiStackTerminalWsClient } from '@/services/terminalWsClient';

export function workspaceTerminal(sdk:PluginUiSdk,post:(data:unknown)=>void,signal:AbortSignal) {
  let socket:AgiStackTerminalWsClient|undefined;
  let key:number|undefined;
  let session:string|null;
  function close() {
    key = undefined;
    socket?.close();
    socket = undefined;
  }
  const current = () => sdk.scope.getSnapshot().sessionId;
  const stop = sdk.scope.subscribe(()=>{ if (session !== current()) close(); });
  signal.addEventListener('abort',()=>{stop();close();},{once:true});
  return (method:string,[token,value,owner]:unknown[]) => {
    signal.throwIfAborted();
    if (typeof token !== 'number' || !Number.isSafeInteger(token) || token <= 0) throw Error();
    if (method === 'terminal.open') {
      if (current() !== owner || typeof value !== 'string' || !/^[A-Za-z0-9_.-]{1,160}$/.test(value)) throw Error();
      close();
      key = token;
      session = current();
      const send = (message:object) => {
        if (!signal.aborted && key === token && session === current()) post({terminal:token,...message});
      };
      socket = new AgiStackTerminalWsClient(value,frame=>send({frame}),status=>send({status}),sdk.routes.wsUrl,session);
      socket.connect();
      return;
    }
    if (token !== key || current() !== session) return;
    if (method === 'terminal.close') return close();
    if (method === 'terminal.send' && value && typeof value === 'object' && 'type' in value) {
      if (value.type === 'input' && 'data' in value && typeof value.data === 'string' && value.data.length <= 1_048_576) {
        return socket?.send({type:'input',data:value.data});
      }
      if (value.type === 'resize' && 'cols' in value && 'rows' in value &&
          typeof value.cols === 'number' && typeof value.rows === 'number' &&
          Number.isInteger(value.cols) && Number.isInteger(value.rows) &&
          value.cols > 0 && value.cols <= 400 && value.rows > 0 && value.rows <= 160) {
        return socket?.send({type:'resize',cols:value.cols,rows:value.rows});
      }
    }
    throw Error();
  };
}
