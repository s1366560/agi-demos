import type { PlanSnapshot } from '@agistack/plan-todo-ui';

/** Only the selected session controller can publish. The card and tab
 * receive copies, and send their actions back to that same controller. */
export function planChannel(session:string|null, publish:(snapshot:PlanSnapshot | undefined)=>void) {
  let send:((message:unknown)=>void)|undefined;
  let sequence = 0;
  const pending = new Map<number,(ok:boolean)=>void>();
  const listeners = new Set<(id:string)=>void>();
  const unavailable = () => Error('Plan controller unavailable');
  return {
    connect(post:(message:unknown)=>void, signal:AbortSignal) {
      send = post;
      signal.addEventListener('abort',()=>{
        if (send !== post) return;
        send = undefined;
        for (const settle of pending.values()) settle(false);
        publish(undefined);
      },{once:true});
    },
    onResume(listener:(id:string)=>void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    receive(event:unknown,value:unknown,ok?:unknown) {
      if (!send) return;
      if (event === 'result' && typeof value === 'number') pending.get(value)?.(ok === true);
      if (event === 'resume' && session && value === session) listeners.forEach(fn=>fn(session));
      if (event === 'snapshot' && value && typeof value === 'object') {
        const next = value as PlanSnapshot;
        if (next.sessionId === session && Array.isArray(next.todos) &&
            ['unknown','plan','execute'].includes(next.mode) && (!next.plan || next.plan.session_id === session)) publish(next);
      }
    },
    call(method:string,...args:unknown[]):Promise<void> {
      if (!send || pending.size >= 64) return Promise.reject(unavailable());
      const id = ++sequence;
      const post = send;
      return new Promise<void>((resolve,reject)=>{
        const timer = window.setTimeout(()=>finish(false),60000);
        function finish(ok:boolean) {
          window.clearTimeout(timer);
          pending.delete(id);
          if (ok) resolve();
          else reject(unavailable());
        }
        pending.set(id,finish);
        post({type:'plan',id,method,args});
      });
    },
  };
}
