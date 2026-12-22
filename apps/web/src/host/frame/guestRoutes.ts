import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export type Request = <T>(method:string,...args:unknown[])=>Promise<T>;
export type Send = (method:string,...args:unknown[])=>void;

export function guestRoutes(request:Request, send:Send, skills = false):PluginUiSdk['routes'] {
  let serial = 0;
  async function* read<T>(method:string,path:string,body:unknown,signal?:AbortSignal) {
    signal?.throwIfAborted();
    const id = ++serial;
    const stop = () => send('stop',id);
    signal?.addEventListener('abort',stop,{once:true});
    try {
      await request(method,id,path,body);
      while (true) {
        signal?.throwIfAborted();
        const item = await request<IteratorResult<T>>('next',id);
        signal?.throwIfAborted();
        if (item.done) return;
        yield item.value;
      }
    } finally {
      signal?.removeEventListener('abort',stop);
      stop();
    }
  }
  async function load<T>(method:string,path:string,init?:RequestInit) {
    const id = ++serial;
    const abort = () => send('cancel',id);
    const signal = init?.signal;
    signal?.throwIfAborted();
    signal?.addEventListener('abort',abort,{once:true});
    try {
      const data = await request<T>(method,id,path,init?.method,init?.body,
        Array.from(new Headers(init?.headers).entries()),init?.cache === 'no-store');
      signal?.throwIfAborted();
      return data;
    } finally { signal?.removeEventListener('abort',abort); }
  }
  return {
    url:() => {throw Error('Use fetchBlob for isolated media');},
    fetch:<T>(path:string,init?:RequestInit)=>load<T>('fetch',path,init),
    async fetchWithHeaders<T>(path:string,init?:RequestInit) {
      if (skills) {
        if (path !== '/skills' || init) throw Error('Unsupported scan');
        const {data,scan} = await request<{data:T;scan:string|null}>('skillsScan');
        const headers = new Headers();
        if (scan) headers.set('x-agistack-skills-scan',scan);
        return {data,headers};
      }
      const {data,oldest,more}=await load<{data:T;oldest:string|null;more:string|null}>('pagination',path,init);
      const headers=new Headers();
      if (oldest!==null) headers.set('x-oldest-seq',oldest);
      if (more!==null) headers.set('x-has-more',more);
      return {data,headers};
    },
    fetchBlob:(path,signal)=>load<Blob>('blob',path,{signal}),
    stream:(path,body,options) => read('stream',path,body,options?.signal),
    eventSource:(path,options) => read('eventSource',path,options?.lastEventId,options?.signal),
  };
}
