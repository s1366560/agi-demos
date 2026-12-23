import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { FailureInfo } from '@/generated/FailureInfo';

function token(input:unknown):number {
  if (typeof input !== 'number' || !Number.isSafeInteger(input) || input <= 0) throw Error();
  return input;
}
function path(input:unknown) {
  if (typeof input !== 'string' || input.length > 2048) throw Error();
  return input;
}

// Web Locks are unavailable to opaque origins. Hold the lock in the parent
// until the stream finishes or the document cancels it, including idle reads.
async function acquire(plugin:string, signal:AbortSignal) {
  if (!navigator.locks) return;
  await new Promise<void>((resolve,reject) => {
    void navigator.locks.request(plugin+'.stream',{ifAvailable:true},async lock => {
      if (!lock) return reject(Object.assign(Error(),{failure:{code:'STREAM_IN_USE'}}));
      signal.throwIfAborted();
      const closed = new Promise<void>(done => signal.addEventListener('abort',()=>done(),{once:true}));
      resolve();
      await closed;
    }).catch(reject);
  });
}

export function frameRoutes(sdk:PluginUiSdk, lifetime:AbortSignal) {
  const reads = new Map<number,AbortController>();
  const streams = new Map<number,{controller:AbortController; iterator?:AsyncIterator<unknown>; busy:boolean}>();
  async function stop(id:number) {
    const stream = streams.get(id);
    streams.delete(id);
    stream?.controller.abort();
    await stream?.iterator?.return?.();
  }
  lifetime.addEventListener('abort',()=>{
    for (const controller of reads.values()) controller.abort();
    for (const id of streams.keys()) void stop(id).catch(()=>{});
  },{once:true});
  return async (method:string,[a,b,c,d,e,noStore]:unknown[]) => {
    lifetime.throwIfAborted();
    const id = token(a);
    switch (method) {
      case 'blob':
      case 'pagination':
      case 'fetch': {
        if (reads.has(id) || reads.size >= 64 || (c != null && typeof c !== 'string')) break;
        const verb = c?.toUpperCase() ?? 'GET';
        if (!['GET','POST','PUT','PATCH','DELETE'].includes(verb) || (d != null && typeof d !== 'string')) break;
        const headers = new Headers();
        if (Array.isArray(e)) for (const [key,value] of e) {
          if (['content-type','accept','if-match'].includes(key)) headers.set(key,value);
        }
        const controller = new AbortController();
        reads.set(id,controller);
        try {
          if (method==='blob') {
            if (!sdk.routes.fetchBlob || verb!=='GET' || d!=null) throw Error();
            return await sdk.routes.fetchBlob(path(b),controller.signal);
          }
          if (method==='pagination') {
            if (!sdk.routes.fetchWithHeaders || verb!=='GET' || d!=null) throw Error();
            const {data,headers:response}=await sdk.routes.fetchWithHeaders(path(b),{
              method:verb,headers,signal:controller.signal,redirect:'error',
              ...(noStore===true ? {cache:'no-store'} : {}),
            });
            // No authentication, cookie or infrastructure headers cross the boundary.
            return {data,oldest:response.get('x-oldest-seq'),more:response.get('x-has-more')};
          }
          return await sdk.routes.fetch(path(b),{method:verb,body:d,headers,signal:controller.signal,redirect:'error',
            ...(noStore === true ? {cache:'no-store'} : {})});
        } finally { reads.delete(id); }
      }
      case 'cancel': return reads.get(id)?.abort();
      case 'stream':
      case 'eventSource': {
        if (streams.has(id) || streams.size >= 8) break;
        const url = path(b);
        const controller = new AbortController();
        const signal = controller.signal;
        const item = {controller,busy:false,iterator:undefined as AsyncIterator<unknown>|undefined};
        streams.set(id,item);
        try {
          if (method === 'eventSource') {
            if (!sdk.routes.eventSource || (c != null && (typeof c !== 'string' || c.length > 256 || /[\0\r\n]/.test(c)))) throw Error();
            await acquire(sdk.pluginId,signal);
            signal.throwIfAborted();
            item.iterator = sdk.routes.eventSource(url,{signal,lastEventId:c ?? undefined})[Symbol.asyncIterator]();
          } else {
            item.iterator = sdk.routes.stream(url,c,{signal})[Symbol.asyncIterator]();
          }
          return;
        } catch (error) {
          if (streams.get(id) === item) await stop(id);
          throw error;
        }
      }
      case 'next': {
        const item = streams.get(id);
        if (!item?.iterator || item.busy) break;
        item.busy = true;
        try {
          const result = await item.iterator.next();
          if (result.done && streams.get(id) === item) await stop(id);
          return result;
        } catch (error) {
          if (streams.get(id) === item) await stop(id);
          throw error;
        } finally { item.busy = false; }
      }
      case 'stop': return stop(id);
    }
    throw Error('Invalid route request');
  };
}

export function frameError(error:unknown, operationPath?:unknown) {
  const {status,failure} = (error ?? {}) as {status?:unknown;failure?:Partial<FailureInfo>};
  const code = failure?.code;
  const delay = failure?.retry_after_ms;
  // Give a review its correlation id only when the caller already supplied it.
  const operation = typeof operationPath === 'string'
    ? /^\/operations\/([A-Za-z0-9_-]{1,128})(?:\/review)?(?:\?|$)/.exec(operationPath)?.[1] : undefined;
  return {error:true,status:typeof status === 'number' ? status : 0,
    failure:failure && {
      ...(operation && failure.operation_id === operation ? {operation_id:operation} : {}),
      code:typeof code === 'string' && /^[A-Z0-9_]{1,80}$/.test(code) ? code : undefined,
      retry_after_ms:typeof delay === 'number' && Number.isFinite(delay) ? delay : undefined,
    }};
}
