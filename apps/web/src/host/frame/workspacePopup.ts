// A popup never reparents a live frame (that would replace its document).
// Bounds and dismissal are host-owned. The guest can only request a fixed kind.
export function workspacePopup(frame:HTMLIFrameElement, send:(data:unknown)=>void, signal:AbortSignal) {
  let saved:string|undefined;
  const restore = () => {
    if (saved == null) return;
    if (frame.matches(':popover-open')) frame.hidePopover();
    frame.removeAttribute('popover');
    frame.style.cssText = saved;
    saved = undefined;
  };
  const dismiss = () => {
    if (saved == null) return;
    send({method:'dismiss'});
    restore();
  };
  signal.addEventListener('abort',restore,{once:true});
  window.addEventListener('resize',dismiss,{signal});
  window.addEventListener('pointerdown',event=>{
    if (event.target !== frame) dismiss();
  },{capture:true,signal});
  window.addEventListener('focusin',event=>{
    if (event.target !== frame) dismiss();
  },{signal});
  return (kind:unknown,gesture:boolean,selector:boolean) => {
    if (kind === 'close') return restore();
    if (kind !== 'dialog' && !(kind === 'menu' && selector)) throw Error();
    if (!gesture && saved == null) throw Error();
    const box = frame.getBoundingClientRect();
    const menu = kind === 'menu';
    const up = box.top > window.innerHeight-box.bottom;
    const width = Math.min(window.innerWidth-16,menu?Math.max(400,box.width):880);
    const height = Math.min(window.innerHeight-16,menu?Math.min(512,up?box.bottom:window.innerHeight-box.top):700);
    const left = menu ? Math.min(box.left,window.innerWidth-width-8) : (window.innerWidth-width)/2;
    const top = menu ? up ? box.bottom-height : box.top : (window.innerHeight-height)/2;
    if (saved == null) {
      saved = frame.style.cssText;
      frame.setAttribute('popover','manual');
      frame.showPopover();
    }
    Object.assign(frame.style,{position:'fixed',inset:'auto',margin:0,padding:0,
      width:width+'px',height:height+'px',top:top+'px',left:left+'px',background:'transparent'});
    send({method:'position',bottom:menu && up});
  };
}
