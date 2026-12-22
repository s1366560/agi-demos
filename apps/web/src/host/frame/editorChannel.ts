import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { Send } from './guestRoutes';

// The settings SDK has an independent CAS base and shares the page scope.
// A settings mutation invalidates only its own mounted selector. Neither
// credentials nor responses are passed from one document to another.
const selectors = new WeakMap<PluginUiSdk['scope'],Set<()=>void>>();
export function subscribeSelector(sdk:PluginUiSdk, signal:AbortSignal, invalidate:()=>void) {
  const listeners = selectors.get(sdk.scope) ?? new Set();
  selectors.set(sdk.scope,listeners);
  listeners.add(invalidate);
  signal.addEventListener('abort',()=>listeners.delete(invalidate),{once:true});
}
export function invalidateSelectors(sdk:PluginUiSdk) {
  selectors.get(sdk.scope)?.forEach(invalidate=>invalidate());
}

export function editorGuard(register:unknown, signal:AbortSignal, prompt:()=>string) {
  let state:'ready'|'busy'|'dirty' = 'ready';
  let deadline = 0;
  if (typeof register !== 'function') return;
  const remove = register(()=>state === 'ready' ? true :
    state === 'busy' && performance.now() < deadline ? false : prompt());
  signal.addEventListener('abort',remove,{once:true});
  return (next:unknown) => {
    if (next !== 'ready' && next !== 'busy' && next !== 'dirty') return;
    if (next === 'busy' && state !== 'busy') deadline = performance.now()+30000;
    state = next;
  };
}

// The shell always supplies its own discard copy. Never send the editor's
// unsaved values, diagnostic text or a guest-controlled confirmation prompt.
export function guestEditor(send:Send) {
  const guards = new Set<()=>boolean|string>();
  let current = 'ready';
  function publish() {
    const values = [...guards].map(guard=>guard());
    const state = values.includes(false) ? 'busy' : values.some(v=>typeof v === 'string') ? 'dirty' : 'ready';
    if (current !== state) send('guard',state);
    current = state;
  }
  window.addEventListener('keydown',event=>{
    if (event.key === 'Escape' && event.isTrusted && !event.defaultPrevented &&
        !document.querySelector('dialog[open],[role="dialog"]')) send('close');
  });
  return (guard:()=>boolean|string)=>{
    guards.add(guard);
    queueMicrotask(publish);
    return ()=>{guards.delete(guard);queueMicrotask(publish);};
  };
}
