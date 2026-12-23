// One controller per lease executes actions. A display document never
// owns recovery or starts an extra provider for an approval card.
export function guestPlan(send:(method:string,...args:unknown[])=>void,
  request:<T>(method:string,...args:unknown[])=>Promise<T>) {
  type Handlers = Record<string,(...args:never[])=>Promise<void>>;
  let handlers:Handlers|undefined;
  const port = {
    publish:(event:string,value:unknown)=>send('planEvent',event,value),
    bind(next:Handlers) {
      handlers = next;
      return ()=>{ if (handlers === next) handlers = undefined; };
    },
    invoke:(method:string,...args:unknown[])=>request<void>('planInvoke',method,...args),
  };
  async function execute(id:number,method:string,args:never[]) {
    if (!handlers || !Object.hasOwn(handlers,method)) return send('planEvent','result',id,false);
    try {
      await handlers[method](...args);
      send('planEvent','result',id,true);
    } catch {
      send('planEvent','result',id,false);
    }
  }
  return {port,execute};
}
