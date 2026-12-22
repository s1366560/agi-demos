import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import type { Send } from './guestRoutes';

export function selectorPorts(ui:ClientUiContributions|undefined, module:Record<string,unknown>, version?:string) {
  const ports = ui?.ports;
  const bindings = ports?.version === 1 ? ports.bindings :
    !ports && (version === undefined || version.startsWith('0.2.')) ? module : undefined;
  if (!bindings || !Object.hasOwn(bindings,'LlmProvider') || !Object.hasOwn(bindings,'ActiveModelSelector') ||
      typeof bindings.LlmProvider !== 'function' || typeof bindings.ActiveModelSelector !== 'function') return;
  return bindings;
}

// The existing selector owns the model catalogue, keyboard handling, and
// writes. Only the requested menu height crosses into the host document.
export function selectorSurface(root:HTMLElement,send:Send) {
  const style = document.createElement('style');
  style.textContent = `
    html, body { background:transparent !important; overflow:hidden !important; }
    #root.inline { display:flex; flex-direction:column; height:100%; width:100%; overflow:visible; align-items:flex-start; justify-content:flex-end; }
    #root.inline .model-selector-wrap { margin-left:var(--selector-left,0px); }
    #root.inline .model-selector-trigger { max-width:var(--selector-width,min(100vw,160px)); }
    #root.inline [role=listbox] { left:calc(0px - var(--selector-left,0px)); min-width:0; width:100vw;
      max-height:min(320px,calc(100vh - 32px)); box-sizing:border-box; }
  `;
  document.head.append(style);
  let height = 0;
  let menu:HTMLElement|null = null;
  const measure = () => {
    const next = menu ? Math.min(320,menu.scrollHeight+2)+32 : 0;
    if (next === height) return;
    height = next;
    if (!next) root.style.removeProperty('--selector-left');
    send('popup',next);
  };
  const resize = new ResizeObserver(measure);
  new MutationObserver(()=>{
    const current = root.querySelector<HTMLElement>('[role=listbox]');
    if (current === menu) return;
    resize.disconnect();
    menu = current;
    if (menu) resize.observe(menu);
    measure();
  }).observe(root,{childList:true,subtree:true});
  return {
    dismiss() {
      if (menu) document.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
    },
    bounds(offset:number,width:number) {
      root.style.setProperty('--selector-left',offset+'px');
      root.style.setProperty('--selector-width',width+'px');
    },
  };
}
