import type { RecoveryStore } from '@agistack/plugin-ui-sdk';
import type { Request, Send } from './guestRoutes';

export function guestPage(request:Request, send:Send) {
  const subscribers = new Map<string,Set<(id:string)=>void>>();
  function recovery(scope:string):RecoveryStore {
    return {
      load:()=>request('recovery','load',scope),
      saveDraft:draft=>request<void>('recovery','draft',scope,draft).catch(()=>{}),
      remember:(operation,clear)=>request<boolean>('recovery','remember',scope,operation,clear).catch(()=>false),
      forget(id) {
        subscribers.get(scope)?.forEach(fn=>fn(id));
        return request<boolean>('recovery','forget',scope,id).catch(()=>false);
      },
      onForget(fn) {
        const set = subscribers.get(scope) ?? new Set();
        set.add(fn);
        subscribers.set(scope,set);
        return () => {
          set.delete(fn);
          if (!set.size) subscribers.delete(scope);
        };
      },
    };
  }
  return {
    recovery,
    indicator:(unread:number|null,pending:number|null)=>send('indicator',unread,pending),
    modal:(visible:boolean)=>send('modal',visible),
    changes:(dirty:boolean)=>send('changes',dirty),
    copyDiagnostic:(value:string)=>request<void>('copyDiagnostic',value),
  };
}

// A settings dialog or the host bell moves focus out of the entire document.
// Returning focus to an iframe alone does not restore its text selection.
export function pageFocus(send:Send, fields:()=>Record<string,unknown>) {
  let last:HTMLElement | undefined;
  document.addEventListener('focusin',event=>{
    if (event.target instanceof HTMLElement && fields().visible) last = event.target;
  });
  window.addEventListener('keydown',event=>{
    if (event.defaultPrevented || event.isComposing || !fields().visible) return;
    if ((event.metaKey || event.ctrlKey) && event.key === ',') {
      event.preventDefault();
      send('settings','general');
    } else if (event.key === 'Escape' && !document.querySelector('dialog[open]')) {
      event.preventDefault();
      send('close');
    }
  });
  return () => {
    if (!fields().viewMounted) last = undefined;
    else if (fields().visible && last?.isConnected) last.focus({preventScroll:true});
  };
}
